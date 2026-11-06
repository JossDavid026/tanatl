//! Trust confirmations pin the exact scanned key, never a subsequent scan.
use super::{
    failure, private_dir, private_file,
    process::{Running, TIMEOUT},
    Location,
};
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct HostKey {
    pub kind: String,
    pub key: String,
}
struct Pending {
    endpoint: String,
    directory: PathBuf,
    key: HostKey,
    created: Instant,
}
static PENDING: OnceLock<Mutex<BTreeMap<String, Pending>>> = OnceLock::new();
static KNOWN_LOCK: Mutex<()> = Mutex::new(());

fn endpoint(loc: &Location) -> String {
    format!("[{}]:{}", loc.host.to_ascii_lowercase(), loc.port)
}
pub(super) fn known_file(directory: &Path) -> PathBuf {
    directory.join("known_hosts")
}

pub(super) fn check(directory: &Path, loc: &Location) -> Result<HostKey, Value> {
    let _guard = KNOWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = read_known(directory).map_err(|_| failure("config"))?;
    let endpoint = endpoint(loc);
    let existing = saved
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let host = fields.next()?;
            let kind = fields.next()?;
            let key = fields.next()?;
            (host == endpoint).then(|| HostKey {
                kind: kind.into(),
                key: key.into(),
            })
        })
        .collect::<Vec<_>>();
    if let Some(key) = existing.into_iter().next() {
        // SSH verifies the pinned key itself. Repeated unauthenticated scans can
        // trigger OpenSSH per-source penalties even for valid users.
        return Ok(key);
    }
    drop(_guard);
    let output = Running::spawn(
        Command::new("ssh-keyscan").args([
            "-T",
            "5",
            "-p",
            &loc.port.to_string(),
            "-t",
            "ed25519,ecdsa,rsa",
            &loc.host,
        ]),
        None,
    )
    .and_then(|process| process.finish(TIMEOUT))
    .map_err(|code| failure(&code))?;
    let keys = parse_scan(&output);
    if keys.is_empty() {
        return Err(failure("offline"));
    }
    let key = keys.into_iter().next().unwrap();
    let decoded = STANDARD.decode(&key.key).map_err(|_| failure("offline"))?;
    let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(decoded)));
    let mut random = [0; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut random))
        .map_err(|_| failure("config"))?;
    let token = STANDARD_NO_PAD.encode(random);
    let mut pending = PENDING
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    pending.retain(|_, value| value.created.elapsed() < Duration::from_secs(300));
    if pending.len() >= 32 {
        pending.clear();
    }
    pending.insert(
        token.clone(),
        Pending {
            endpoint,
            directory: directory.into(),
            key: key.clone(),
            created: Instant::now(),
        },
    );
    Err(
        json!({"ok":0,"code":"hostkey","host":loc.host,"port":loc.port,"fingerprint":fingerprint,"keyType":key.kind,"trustToken":token,"error":"Confirma la huella SSH con el administrador del servidor antes de confiar en esta conexión."}),
    )
}

pub(super) fn confirm(directory: &Path, loc: &Location, value: &Value) -> Value {
    let Some(token) = value
        .get("trustToken")
        .and_then(Value::as_str)
        .filter(|token| token.len() <= 128)
    else {
        return failure("badinput");
    };
    let mut pending = PENDING
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(candidate) = pending.get(token) else {
        return failure("trustexpired");
    };
    if candidate.endpoint != endpoint(loc)
        || candidate.directory != directory
        || candidate.created.elapsed() >= Duration::from_secs(300)
    {
        return failure("trustexpired");
    }
    let candidate = pending.remove(token).unwrap();
    drop(pending);
    let _guard = KNOWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let result = (|| -> Result<(), String> {
        let saved = read_known(directory)?;
        // A late confirmation cannot replace a key trusted by another request.
        if saved
            .lines()
            .any(|line| line.split_whitespace().next() == Some(&candidate.endpoint))
        {
            return Err("hostkeychanged".into());
        }
        let mut file = private_file(&known_file(directory))?;
        file.write_all(
            format!(
                "{} {} {}\n",
                candidate.endpoint, candidate.key.kind, candidate.key.key
            )
            .as_bytes(),
        )
        .map_err(|_| "config".to_string())?;
        file.sync_all().map_err(|_| "config".to_string())?;
        Ok(())
    })();
    match result {
        Ok(()) => json!({"ok":1}),
        Err(code) => failure(&code),
    }
}

fn read_known(directory: &Path) -> Result<String, String> {
    private_dir(directory)?;
    let mut file = private_file(&known_file(directory))?;
    if file.metadata().map_err(|_| "config")?.len() > 1024 * 1024 {
        return Err("config".into());
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|_| "config".to_string())?;
    Ok(contents)
}

fn parse_scan(bytes: &[u8]) -> Vec<HostKey> {
    let mut keys = String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() != 3
                || !matches!(
                    fields[1],
                    "ssh-ed25519"
                        | "ecdsa-sha2-nistp256"
                        | "ecdsa-sha2-nistp384"
                        | "ecdsa-sha2-nistp521"
                        | "ssh-rsa"
                )
            {
                return None;
            }
            let decoded = STANDARD.decode(fields[2]).ok()?;
            if decoded.len() < 4 || decoded.len() > 8192 {
                return None;
            }
            let length = u32::from_be_bytes(decoded[..4].try_into().ok()?) as usize;
            if decoded.get(4..4 + length)? != fields[1].as_bytes() {
                return None;
            }
            Some(HostKey {
                kind: fields[1].into(),
                key: fields[2].into(),
            })
        })
        .collect::<Vec<_>>();
    keys.sort_by_key(|key| {
        if key.kind == "ssh-ed25519" {
            0
        } else if key.kind.starts_with("ecdsa") {
            1
        } else {
            2
        }
    });
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scanner_ignores_banner_and_malformed_keys() {
        assert!(parse_scan(
            b"# comment\nlocalhost ssh-ed25519 invalid\nlocalhost ssh-rsa YWJjZA==\n"
        )
        .is_empty());
        let key = STANDARD.encode([
            0, 0, 0, 11, b's', b's', b'h', b'-', b'e', b'd', b'2', b'5', b'5', b'1', b'9', 1, 2, 3,
        ]);
        assert_eq!(
            parse_scan(format!("localhost ssh-ed25519 {key}\n").as_bytes()).len(),
            1
        );
    }
    #[test]
    fn trust_tokens_bind_endpoint_and_pin_only_the_displayed_key_once() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("sshfs");
        private_dir(&directory).unwrap();
        let loc = Location::parse(&json!({"host":"127.0.0.1","port":2226}), false).unwrap();
        let key = HostKey {
            kind: "ssh-ed25519".into(),
            key: "exact-displayed-test-key".into(),
        };
        let token = format!("unit-{}", directory.display());
        PENDING
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(
                token.clone(),
                Pending {
                    endpoint: endpoint(&loc),
                    directory: directory.clone(),
                    key: key.clone(),
                    created: Instant::now(),
                },
            );
        let value = json!({"trustToken":token});
        let wrong_endpoint =
            Location::parse(&json!({"host":"127.0.0.2","port":2226}), false).unwrap();
        assert_eq!(
            confirm(&directory, &wrong_endpoint, &value)["code"],
            "trustexpired"
        );
        assert_eq!(confirm(&directory, &loc, &value)["ok"], 1);
        assert_eq!(
            fs::read_to_string(known_file(&directory)).unwrap(),
            format!("{} {} {}\n", endpoint(&loc), key.kind, key.key)
        );
        assert_eq!(confirm(&directory, &loc, &value)["code"], "trustexpired");
        PENDING.get().unwrap().lock().unwrap().insert(
            token.clone(),
            Pending {
                endpoint: endpoint(&loc),
                directory: directory.clone(),
                key: HostKey {
                    kind: key.kind,
                    key: "different-late-test-key".into(),
                },
                created: Instant::now(),
            },
        );
        assert_eq!(confirm(&directory, &loc, &value)["code"], "hostkeychanged");
        assert!(!fs::read_to_string(known_file(&directory))
            .unwrap()
            .contains("different-late-test-key"));
    }
}
