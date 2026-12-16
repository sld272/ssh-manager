use crate::{Authentication, Error, Result, model::Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::OsString,
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};

/// Embedders may supply their own local credential provider. Secrets never enter catalog models.
pub trait CredentialStore {
    fn get(&self, reference: &str) -> Result<Zeroizing<String>>;
    fn set(&self, reference: &str, secret: &str) -> Result<()>;
    fn delete(&self, reference: &str) -> Result<()>;
}
/// A dedicated executable isolates keychain policy and identity from the CLI and embedding applications.
/// On Windows it reads the Credential Manager.
pub struct SystemCredentials {
    pub helper_executable: PathBuf,
}
impl SystemCredentials {
    #[cfg(target_os = "linux")]
    fn invoke(
        &self,
        _reference: &str,
        _action: &str,
        _input: Option<Vec<u8>>,
    ) -> Result<Zeroizing<String>> {
        // On a Linux desktop with a locked collection, keyring's current Secret Service adapter calls Unlock and Prompt automatically.
        Err(Error::new(
            "credential_backend_not_ready",
            "此平台的密码存储尚未开放，请使用密钥文件或 ssh-agent",
        ))
    }
    #[cfg(any(target_os = "macos", windows))]
    fn invoke(
        &self,
        reference: &str,
        action: &str,
        input: Option<Vec<u8>>,
    ) -> Result<Zeroizing<String>> {
        // Installing only the CLI omits this file; fail only when a credential is actually requested.
        crate::error::require(
            self.helper_executable.is_file(),
            "credential_helper_missing",
            "未找到凭据组件，请一同安装 ssh-manager-credentials",
        )?;
        let mut command = std::process::Command::new(&self.helper_executable);
        command
            .env("SSH_MANAGER_CREDENTIAL_HELPER", reference)
            .env("SSH_MANAGER_CREDENTIAL_ACTION", action);
        let mut output = crate::process::run(
            command,
            input.map(crate::process::Input::Bytes),
            Duration::from_secs(5),
            Arc::new(AtomicBool::new(false)),
            65536,
            0,
            None,
        )?;
        // A locked keychain or an executable whose access was revoked must fail within five seconds, without opening a dialog.
        if output.termination.is_some() {
            output.stdout.bytes.zeroize();
            return Err(Error::new(
                "credential_backend_timeout",
                "系统凭据访问超时，请稍后重试",
            ));
        }
        if output.code != Some(0) {
            output.stdout.bytes.zeroize();
            let failure: CredentialFailure = serde_json::from_slice(&output.stderr.bytes)?;
            // A locked keychain returns credential_access_required; show the user how to recover, not the helper's policy details.
            let message = if failure.code == "credential_access_required" {
                "暂时无法读取已保存的凭据，请在本机解锁凭据存储或重新绑定".to_owned()
            } else {
                failure.message
            };
            return Err(Error::new(&failure.code, message));
        }
        let bytes = Zeroizing::new(output.stdout.bytes);
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            Error::new(
                "invalid_credential_encoding",
                "保存的凭据不是 UTF-8 文本，请重新绑定",
            )
        })?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}
impl CredentialStore for SystemCredentials {
    fn get(&self, reference: &str) -> Result<Zeroizing<String>> {
        self.invoke(reference, "get", None)
    }
    fn set(&self, reference: &str, secret: &str) -> Result<()> {
        // Empty input and a multiline value cannot be represented by OpenSSH askpass's one-line response.
        crate::error::require(
            !secret.is_empty() && secret.len() <= 65536 && !secret.contains(['\n', '\r', '\0']),
            "invalid_credential",
            "凭据不能为空、过长或包含换行",
        )?;
        self.invoke(reference, "set", Some(secret.as_bytes().to_vec()))?;
        Ok(())
    }
    fn delete(&self, reference: &str) -> Result<()> {
        self.invoke(reference, "delete", None)?;
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretPurpose {
    LoginPassword,
    KeyPassphrase,
}
#[derive(Debug, Serialize)]
pub struct BindReceipt {
    pub host_id: uuid::Uuid,
    pub connection_id: uuid::Uuid,
    pub purpose: SecretPurpose,
    /// The replaced entry, when the credential store could not delete it.
    pub previous_pending_cleanup: Option<String>,
}
/// Saves the secret under a new reference, points the connection at it, then deletes the replaced entry.
pub fn bind(
    store: &crate::Store,
    credentials: &dyn CredentialStore,
    host: &str,
    connection: Option<&str>,
    purpose: SecretPurpose,
    secret: &str,
) -> Result<BindReceipt> {
    let mut h = store.host(host)?;
    let id = h.connection(connection)?.id;
    let c = h
        .connections
        .iter_mut()
        .find(|c| c.id == id)
        .expect("selected connection belongs to host");
    if purpose == SecretPurpose::KeyPassphrase {
        crate::error::require(
            matches!(c.authentication, Authentication::Key { .. }),
            "key_required",
            "请先为此登录配置选择密钥文件",
        )?;
    }
    let previous = match &c.authentication {
        Authentication::Password { credential_ref } => credential_ref.clone(),
        Authentication::Key { passphrase_ref, .. } => passphrase_ref.clone(),
        Authentication::Agent => None,
    };
    let reference = uuid::Uuid::new_v4().to_string();
    credentials.set(&reference, secret)?;
    match (&mut c.authentication, purpose) {
        (Authentication::Key { passphrase_ref, .. }, SecretPurpose::KeyPassphrase) => {
            *passphrase_ref = Some(reference)
        }
        (authentication, _) => {
            *authentication = Authentication::Password {
                credential_ref: Some(reference),
            }
        }
    }
    store.save(&h)?;
    Ok(BindReceipt {
        host_id: h.id,
        connection_id: id,
        purpose,
        previous_pending_cleanup: previous.filter(|r| credentials.delete(r).is_err()),
    })
}
fn references(h: &crate::Host) -> Vec<String> {
    h.connections
        .iter()
        .filter_map(|c| match &c.authentication {
            Authentication::Password { credential_ref } => credential_ref.clone(),
            Authentication::Key { passphrase_ref, .. } => passphrase_ref.clone(),
            Authentication::Agent => None,
        })
        .collect()
}
/// Saves an edited host. Secrets its logins no longer use are deleted, and a login that now reaches
/// another address or port forgets the old server's key. Returns the references the credential store could not delete.
pub fn update_host(
    store: &crate::Store,
    credentials: &dyn CredentialStore,
    host: &crate::Host,
) -> Result<Vec<String>> {
    let old = store.host(&host.id.to_string())?;
    store.save(host)?;
    for c in &host.connections {
        if let Some(before) = old.connections.iter().find(|o| o.id == c.id)
            && (before.address != c.address || before.port != c.port)
        {
            crate::trust::forget(store, c.id)?;
        }
    }
    let kept = references(host);
    Ok(references(&old)
        .into_iter()
        .filter(|r| !kept.contains(r) && credentials.delete(r).is_err())
        .collect())
}
/// Removes the host, then deletes its saved secrets that no remaining host references.
/// Returns the removed host and the references the credential store could not delete.
pub fn remove_host(
    store: &crate::Store,
    credentials: &dyn CredentialStore,
    host: &str,
) -> Result<(crate::Host, Vec<String>)> {
    let h = store.remove(host)?;
    let remaining: Vec<_> = store.list()?.iter().flat_map(references).collect();
    let pending = references(&h)
        .into_iter()
        .filter(|r| !remaining.contains(r) && credentials.delete(r).is_err())
        .collect();
    Ok((h, pending))
}
/// How OpenSSH's "%.Ns" prints `value`: its first `limit` bytes. A cut inside a character arrives either
/// without the partial character or with it replaced, depending on how the prompt reaches the helper.
fn clipped(value: &str, limit: usize) -> Vec<String> {
    if value.len() <= limit {
        return vec![value.to_owned()];
    }
    let mut end = limit;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut forms = vec![value[..end].to_owned()];
    let lossy = String::from_utf8_lossy(&value.as_bytes()[..limit]).into_owned();
    if lossy != forms[0] {
        forms.push(lossy);
    }
    forms
}
#[cfg(any(target_os = "macos", windows))]
#[derive(Deserialize)]
struct CredentialFailure {
    code: String,
    message: String,
}
#[derive(Serialize, Deserialize)]
struct Request {
    token: String,
    prompt: String,
}
/// Where the askpass helper reaches the broker: a Unix socket in a private directory, or on Windows, whose
/// standard library has no Unix sockets, a loopback TCP port. Either way only the operation's token is answered.
#[cfg(unix)]
mod channel {
    pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};
    pub struct Endpoint {
        _directory: tempfile::TempDir,
        pub listener: Listener,
        pub address: std::ffi::OsString,
    }
    pub fn listen() -> std::io::Result<Endpoint> {
        // Use the OS temporary directory: data roots such as ~/Library/Application Support/... exceed sockaddr_un's path limit.
        let directory = crate::platform::private_temp_dir("sshm-")?;
        let socket = directory.path().join("auth");
        let listener = Listener::bind(&socket)?;
        Ok(Endpoint {
            _directory: directory,
            listener,
            address: socket.into_os_string(),
        })
    }
    pub fn connect(address: &std::ffi::OsStr) -> std::io::Result<Stream> {
        Stream::connect(address)
    }
}
#[cfg(not(unix))]
mod channel {
    pub use std::net::{TcpListener as Listener, TcpStream as Stream};
    pub struct Endpoint {
        pub listener: Listener,
        pub address: std::ffi::OsString,
    }
    pub fn listen() -> std::io::Result<Endpoint> {
        let listener = Listener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?.to_string().into();
        Ok(Endpoint { listener, address })
    }
    pub fn connect(address: &std::ffi::OsStr) -> std::io::Result<Stream> {
        let address: std::net::SocketAddr = address
            .to_str()
            .and_then(|a| a.parse().ok())
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        // Only ever the loopback port the broker printed, never a host from the environment.
        if !address.ip().is_loopback() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Stream::connect_timeout(&address, std::time::Duration::from_secs(3))
    }
}
pub struct Broker {
    _endpoint: channel::Endpoint,
    /// What the askpass helper connects to, passed in SSH_MANAGER_AUTH_SOCKET.
    pub socket: OsString,
    pub token: String,
    pub denied: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    redactions: Vec<Zeroizing<String>>,
}
impl Broker {
    pub fn start(connections: &[Connection], credentials: &dyn CredentialStore) -> Result<Self> {
        let mut prompts = HashMap::<String, Zeroizing<String>>::new();
        for c in connections {
            match &c.authentication {
                Authentication::Password {
                    credential_ref: Some(reference),
                } => {
                    let secret = credentials.get(reference)?;
                    // OpenSSH prints at most 30 bytes of the user and 128 of the host ("%.30s@%.128s").
                    for user in clipped(&c.user, 30) {
                        let host = crate::ssh::alias(c.id);
                        prompts.insert(format!("{user}@{host}'s password: "), secret.clone());
                    }
                }
                Authentication::Key {
                    paths,
                    passphrase_ref: Some(reference),
                } => {
                    let secret = credentials.get(reference)?;
                    // A long key path is cut to its first 100 bytes ("%.100s").
                    for p in paths.iter().flat_map(|p| clipped(p, 100)) {
                        prompts.insert(format!("Enter passphrase for key '{p}': "), secret.clone());
                    }
                }
                _ => {}
            }
        }
        let redactions = prompts.values().cloned().collect();
        let endpoint = channel::listen()?;
        let socket = endpoint.address.clone();
        let listener = endpoint.listener.try_clone()?;
        listener.set_nonblocking(true)?;
        let token = uuid::Uuid::new_v4().to_string();
        let worker_token = token.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let denied = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_denied = denied.clone();
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Some systems hand out accepted connections in the listener's non-blocking mode.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                        let mut data = String::new();
                        if (&mut stream).take(8192).read_to_string(&mut data).is_ok()
                            && let Ok(r) = serde_json::from_str::<Request>(&data)
                            && r.token == worker_token
                        {
                            if let Some(secret) = prompts.get(&r.prompt) {
                                let _ = stream.write_all(secret.as_bytes());
                            } else {
                                worker_denied.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            _endpoint: endpoint,
            socket,
            token,
            denied,
            stop,
            worker: Some(worker),
            redactions,
        })
    }
    pub fn answers_prompts(&self) -> bool {
        !self.redactions.is_empty()
    }
    pub fn redact(&self, s: &mut String) {
        for secret in &self.redactions {
            *s = s.replace(secret.as_str(), "[REDACTED]");
        }
    }
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
        self.token.zeroize();
    }
}
/// Entry used by the CLI before argument parsing. A helper only receives a secret for an exact prompt in this operation.
pub fn askpass(prompt: &str) -> Result<()> {
    let path = std::env::var_os("SSH_MANAGER_AUTH_SOCKET")
        .ok_or_else(|| Error::new("authentication_unavailable", "认证会话不存在"))?;
    let token = std::env::var("SSH_MANAGER_AUTH_TOKEN")
        .map_err(|_| Error::new("authentication_unavailable", "认证会话不存在"))?;
    let mut stream = channel::connect(&path)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(
        serde_json::to_string(&Request {
            token,
            prompt: prompt.into(),
        })?
        .as_bytes(),
    )?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut secret = Zeroizing::new(Vec::new());
    stream.take(65536).read_to_end(&mut secret)?;
    crate::error::require(
        !secret.is_empty(),
        "needs_interaction",
        "此次认证需要用户操作",
    )?;
    std::io::stdout().write_all(&secret)?;
    Ok(())
}
/// Whether a private key file is protected by a passphrase, so saving one would help.
/// A file that cannot be read reports false; connecting reports the missing key instead.
pub fn key_has_passphrase(path: &str) -> bool {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    // PKCS#8 and the older PEM formats state encryption in their headers.
    if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----")
        || text.contains("Proc-Type: 4,ENCRYPTED")
    {
        return true;
    }
    // The OpenSSH format starts with "openssh-key-v1\0", then the cipher name, which is "none" without a passphrase.
    let body: String = text
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    let Ok(bytes) = STANDARD.decode(body) else {
        return false;
    };
    let Some(rest) = bytes.strip_prefix(b"openssh-key-v1\0") else {
        return false;
    };
    let Some((len, rest)) = rest.split_first_chunk::<4>() else {
        return false;
    };
    rest.get(..u32::from_be_bytes(*len) as usize)
        .is_some_and(|cipher| cipher != b"none")
}

#[cfg(test)]
mod tests {
    use super::clipped;

    #[test]
    fn prompts_cut_values_the_way_openssh_prints_them() {
        assert_eq!(clipped("deploy", 30), ["deploy"]);
        let path = format!("/Users/me/{}/id_ed25519", "a".repeat(100));
        assert_eq!(clipped(&path, 100), [path[..100].to_owned()]);
        // "密" takes bytes 99 to 101: the cut drops it, or a replacement character stands in for its first byte.
        let path = format!("{}密钥", "a".repeat(99));
        assert_eq!(
            clipped(&path, 100),
            ["a".repeat(99), format!("{}\u{FFFD}", "a".repeat(99))]
        );
    }
}
