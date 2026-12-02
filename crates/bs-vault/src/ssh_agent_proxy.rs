//! Broker primitive: the SSH agent that a sandboxed session talks to.
//!
//! It is a small proxy in front of real agents. It holds no key and does no cryptography:
//!
//! - The **vault agent** is a private stock `ssh-agent` ([`crate::SshAgentBroker`]) that holds
//!   the Bot Swarm-owned keys of the session.
//! - The **user agent** is the user's own agent. The proxy shows only the keys that the user
//!   linked to this Bot, and it forwards a request for such a key there.
//!
//! What the proxy adds:
//!
//! 1. **It knows the host.** OpenSSH tells the agent which host key a connection is bound to
//!    (`session-bind@openssh.com`). The proxy passes the message to the vault agent, which
//!    checks the host's signature. Only a binding that the vault agent accepted counts.
//! 2. **It signs only SSH logins for a bound host.** A sign request must be a user
//!    authentication request for the bound session. So a signature cannot be used for another
//!    host, and the agent cannot be used to sign other data (a git commit, a file).
//! 3. **It asks first.** An [`SshSignAuthorizer`] decides each use: by a stored grant, or by
//!    asking the user. Every decision can be written to the audit log there.
//!
//! Agent forwarding through a Bot is refused: the proxy does not sign for a forwarded session.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;

use crate::store::VaultError;

const SSH_AGENT_FAILURE: u8 = 5;
const SSH_AGENT_SUCCESS: u8 = 6;
const SSH_AGENTC_REQUEST_IDENTITIES: u8 = 11;
const SSH_AGENT_IDENTITIES_ANSWER: u8 = 12;
const SSH_AGENTC_SIGN_REQUEST: u8 = 13;
const SSH_AGENTC_EXTENSION: u8 = 27;
const SSH_MSG_USERAUTH_REQUEST: u8 = 50;
const SESSION_BIND_EXTENSION: &str = "session-bind@openssh.com";
/// Largest agent message the proxy accepts (the OpenSSH limit).
const MAX_MESSAGE_BYTES: usize = 256 * 1024;

/// One use of a key that the proxy is asked to allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSignAttempt {
    /// Fingerprint of the key (`SHA256:…`).
    pub key_fingerprint: String,
    /// Comment of the key, as its agent reports it.
    pub key_comment: String,
    /// Fingerprint of the host key the SSH session is bound to (`SHA256:…`).
    pub host_key_fingerprint: String,
    /// User name of the login on the host.
    pub user: String,
    /// `true` when the key is the user's own (linked) key, `false` for a Bot Swarm-owned key.
    pub user_key: bool,
}

/// Boxed future returned by [`SshSignAuthorizer::authorize`].
pub type SshSignFuture<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// Decides whether a session may use a key on a host.
pub trait SshSignAuthorizer: Send + Sync {
    /// `true` to sign. The call may wait for the user.
    fn authorize<'a>(&'a self, attempt: &'a SshSignAttempt) -> SshSignFuture<'a>;
}

/// Fingerprint of an SSH public key blob, in the OpenSSH form `SHA256:<base64 without padding>`.
pub fn ssh_fingerprint(key_blob: &[u8]) -> String {
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(key_blob))
    )
}

/// Everything a proxy needs to start.
pub struct SshAgentProxyConfig {
    /// Socket the sandboxed session connects to.
    pub socket: PathBuf,
    /// Socket of the private stock agent with the Bot Swarm-owned keys. It also checks host
    /// bindings, so it is always present, even when it holds no key.
    pub vault_agent: PathBuf,
    /// Socket of the user's own agent and the fingerprints of the keys linked to this session.
    pub user_agent: Option<(PathBuf, HashSet<String>)>,
    /// Decides each use of a key.
    pub authorizer: Arc<dyn SshSignAuthorizer>,
}

struct ProxyState {
    vault_agent: PathBuf,
    user_agent: Option<(PathBuf, HashSet<String>)>,
    authorizer: Arc<dyn SshSignAuthorizer>,
}

/// A running agent proxy. Dropping it stops the proxy and removes its socket.
pub struct SshAgentProxy {
    task: JoinHandle<()>,
    socket: PathBuf,
}

impl std::fmt::Debug for SshAgentProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshAgentProxy")
            .field("socket", &self.socket)
            .finish()
    }
}

impl SshAgentProxy {
    /// Starts the proxy on `runtime`. The call does not block.
    pub fn start(
        runtime: &tokio::runtime::Handle,
        config: SshAgentProxyConfig,
    ) -> Result<Self, VaultError> {
        let _context = runtime.enter();
        let _ = std::fs::remove_file(&config.socket);
        let listener = UnixListener::bind(&config.socket).map_err(|e| {
            VaultError::Backend(format!(
                "SSH agent: could not bind `{}`: {e}",
                config.socket.display()
            ))
        })?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&config.socket, std::fs::Permissions::from_mode(0o600));
        }
        let state = Arc::new(ProxyState {
            vault_agent: config.vault_agent,
            user_agent: config.user_agent,
            authorizer: config.authorizer,
        });
        let task = runtime.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            if let Err(err) = serve_client(stream, state).await {
                                tracing::debug!(error = %err, "SSH agent: client connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "SSH agent: accept failed");
                        break;
                    }
                }
            }
        });
        Ok(Self {
            task,
            socket: config.socket,
        })
    }

    /// Path of the socket the session connects to (the value for `SSH_AUTH_SOCK`).
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for SshAgentProxy {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

// --- Wire format -------------------------------------------------------------------------

async fn read_message<S: AsyncReadExt + Unpin>(stream: &mut S) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match stream.read_exact(&mut len).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "agent message has an invalid length",
        ));
    }
    let mut message = vec![0u8; len];
    stream.read_exact(&mut message).await?;
    Ok(Some(message))
}

async fn write_message<S: AsyncWriteExt + Unpin>(
    stream: &mut S,
    message: &[u8],
) -> std::io::Result<()> {
    stream
        .write_all(&(message.len() as u32).to_be_bytes())
        .await?;
    stream.write_all(message).await?;
    stream.flush().await
}

/// Reads SSH wire values from a byte slice.
struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    fn u8(&mut self) -> Option<u8> {
        let (first, rest) = self.rest.split_first()?;
        self.rest = rest;
        Some(*first)
    }

    fn u32(&mut self) -> Option<u32> {
        if self.rest.len() < 4 {
            return None;
        }
        let (head, rest) = self.rest.split_at(4);
        self.rest = rest;
        Some(u32::from_be_bytes([head[0], head[1], head[2], head[3]]))
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        if self.rest.len() < len {
            return None;
        }
        let (head, rest) = self.rest.split_at(len);
        self.rest = rest;
        Some(head)
    }
}

fn put_string(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(&(value.len() as u32).to_be_bytes());
    out.extend_from_slice(value);
}

/// One identity of an agent: key blob and comment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    blob: Vec<u8>,
    comment: Vec<u8>,
}

fn parse_identities(answer: &[u8]) -> Option<Vec<Identity>> {
    let mut reader = Reader::new(answer);
    if reader.u8()? != SSH_AGENT_IDENTITIES_ANSWER {
        return None;
    }
    let count = reader.u32()?;
    let mut identities = Vec::new();
    for _ in 0..count {
        identities.push(Identity {
            blob: reader.string()?.to_vec(),
            comment: reader.string()?.to_vec(),
        });
    }
    Some(identities)
}

/// The parts of a user authentication request that the agent is asked to sign.
#[derive(Debug, PartialEq, Eq)]
struct UserAuthRequest<'a> {
    session_id: &'a [u8],
    user: &'a [u8],
    key_blob: &'a [u8],
    /// The server host key, when the request names it (`publickey-hostbound-v00@openssh.com`).
    host_key: Option<&'a [u8]>,
}

/// Parses the data of a sign request as an SSH user authentication request (RFC 4252 §7).
/// Returns `None` for any other data.
fn parse_userauth(data: &[u8]) -> Option<UserAuthRequest<'_>> {
    let mut reader = Reader::new(data);
    let session_id = reader.string()?;
    if reader.u8()? != SSH_MSG_USERAUTH_REQUEST {
        return None;
    }
    let user = reader.string()?;
    if reader.string()? != b"ssh-connection" {
        return None;
    }
    let method = reader.string()?;
    if reader.u8()? != 1 {
        return None;
    }
    let _algorithm = reader.string()?;
    let key_blob = reader.string()?;
    let host_key = match method {
        b"publickey" => None,
        b"publickey-hostbound-v00@openssh.com" => Some(reader.string()?),
        _ => return None,
    };
    if !reader.rest.is_empty() || session_id.is_empty() {
        return None;
    }
    Some(UserAuthRequest {
        session_id,
        user,
        key_blob,
        host_key,
    })
}

// --- One client connection ------------------------------------------------------------------

/// A host binding that the vault agent accepted.
struct Binding {
    host_key: Vec<u8>,
    session_id: Vec<u8>,
}

struct Client {
    state: Arc<ProxyState>,
    vault: Option<UnixStream>,
    user: Option<UnixStream>,
    bindings: Vec<Binding>,
    /// A forwarded session was bound on this connection: the proxy signs nothing more here.
    forwarded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Upstream {
    Vault,
    User,
}

impl Client {
    /// Sends `message` to an upstream agent and returns its answer. `None` when the agent
    /// cannot be reached or closes the connection.
    async fn ask(&mut self, upstream: Upstream, message: &[u8]) -> Option<Vec<u8>> {
        let (slot, path) = match upstream {
            Upstream::Vault => (&mut self.vault, Some(self.state.vault_agent.clone())),
            Upstream::User => (
                &mut self.user,
                self.state.user_agent.as_ref().map(|(path, _)| path.clone()),
            ),
        };
        if slot.is_none() {
            *slot = UnixStream::connect(path?).await.ok();
        }
        let stream = slot.as_mut()?;
        if write_message(stream, message).await.is_err() {
            *slot = None;
            return None;
        }
        match read_message(stream).await {
            Ok(Some(answer)) => Some(answer),
            _ => {
                *slot = None;
                None
            }
        }
    }

    /// The identities this session may see: every vault key, and the linked keys of the user.
    async fn identities(&mut self) -> Vec<(Upstream, Identity)> {
        let request = [SSH_AGENTC_REQUEST_IDENTITIES];
        let mut all = Vec::new();
        if let Some(answer) = self.ask(Upstream::Vault, &request).await {
            for identity in parse_identities(&answer).unwrap_or_default() {
                all.push((Upstream::Vault, identity));
            }
        }
        let linked = self
            .state
            .user_agent
            .as_ref()
            .map(|(_, linked)| linked.clone())
            .unwrap_or_default();
        if !linked.is_empty() {
            if let Some(answer) = self.ask(Upstream::User, &request).await {
                for identity in parse_identities(&answer).unwrap_or_default() {
                    if linked.contains(&ssh_fingerprint(&identity.blob))
                        && !all.iter().any(|(_, known)| known.blob == identity.blob)
                    {
                        all.push((Upstream::User, identity));
                    }
                }
            }
        }
        all
    }

    async fn handle(&mut self, message: &[u8]) -> Vec<u8> {
        let failure = vec![SSH_AGENT_FAILURE];
        match message.first().copied() {
            Some(SSH_AGENTC_REQUEST_IDENTITIES) => {
                let identities = self.identities().await;
                let mut answer = vec![SSH_AGENT_IDENTITIES_ANSWER];
                answer.extend_from_slice(&(identities.len() as u32).to_be_bytes());
                for (_, identity) in &identities {
                    put_string(&mut answer, &identity.blob);
                    put_string(&mut answer, &identity.comment);
                }
                answer
            }
            Some(SSH_AGENTC_EXTENSION) => self.extension(message).await.unwrap_or(failure),
            Some(SSH_AGENTC_SIGN_REQUEST) => self.sign(message).await.unwrap_or(failure),
            // Adding, removing and locking keys are not for a sandboxed session.
            _ => failure,
        }
    }

    /// `session-bind@openssh.com`: record the host of this connection, if the vault agent
    /// accepts the host's signature.
    async fn extension(&mut self, message: &[u8]) -> Option<Vec<u8>> {
        let mut reader = Reader::new(&message[1..]);
        if reader.string()? != SESSION_BIND_EXTENSION.as_bytes() {
            return None;
        }
        let host_key = reader.string()?.to_vec();
        let session_id = reader.string()?.to_vec();
        let _signature = reader.string()?;
        let forwarding = reader.u8()? != 0;

        // The stock agent verifies that the host key signed the session identifier.
        let verdict = self.ask(Upstream::Vault, message).await?;
        if verdict.first() != Some(&SSH_AGENT_SUCCESS) {
            return None;
        }
        // Keep the user's agent in step. Its answer does not matter: some agents do not know
        // this extension.
        if self.state.user_agent.is_some() {
            let _ = self.ask(Upstream::User, message).await;
        }
        if forwarding {
            self.forwarded = true;
        }
        self.bindings.push(Binding {
            host_key,
            session_id,
        });
        Some(vec![SSH_AGENT_SUCCESS])
    }

    async fn sign(&mut self, message: &[u8]) -> Option<Vec<u8>> {
        let mut reader = Reader::new(&message[1..]);
        let key_blob = reader.string()?;
        let data = reader.string()?;
        let _flags = reader.u32()?;

        // Only an SSH login is signed, and only for a session whose host is known.
        let request = parse_userauth(data)?;
        if self.forwarded || request.key_blob != key_blob {
            return None;
        }
        let binding = self
            .bindings
            .iter()
            .find(|binding| binding.session_id == request.session_id)?;
        if request
            .host_key
            .is_some_and(|named| named != binding.host_key.as_slice())
        {
            return None;
        }
        let host_key_fingerprint = ssh_fingerprint(&binding.host_key);
        let user = String::from_utf8_lossy(request.user).into_owned();

        let (upstream, identity) = self
            .identities()
            .await
            .into_iter()
            .find(|(_, identity)| identity.blob == key_blob)?;
        let attempt = SshSignAttempt {
            key_fingerprint: ssh_fingerprint(key_blob),
            key_comment: String::from_utf8_lossy(&identity.comment).into_owned(),
            host_key_fingerprint,
            user,
            user_key: upstream == Upstream::User,
        };
        let authorizer = Arc::clone(&self.state.authorizer);
        if !authorizer.authorize(&attempt).await {
            return None;
        }
        self.ask(upstream, message).await
    }
}

async fn serve_client(mut stream: UnixStream, state: Arc<ProxyState>) -> std::io::Result<()> {
    let mut client = Client {
        state,
        vault: None,
        user: None,
        bindings: Vec::new(),
        forwarded: false,
    };
    while let Some(message) = read_message(&mut stream).await? {
        let answer = client.handle(&message).await;
        write_message(&mut stream, &answer).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn userauth(method: &[u8], session_id: &[u8], host_key: Option<&[u8]>) -> Vec<u8> {
        let mut data = Vec::new();
        put_string(&mut data, session_id);
        data.push(SSH_MSG_USERAUTH_REQUEST);
        put_string(&mut data, b"git");
        put_string(&mut data, b"ssh-connection");
        put_string(&mut data, method);
        data.push(1);
        put_string(&mut data, b"ssh-ed25519");
        put_string(&mut data, b"KEYBLOB");
        if let Some(host_key) = host_key {
            put_string(&mut data, host_key);
        }
        data
    }

    #[test]
    fn only_a_user_authentication_request_parses() {
        let plain = userauth(b"publickey", b"SESSION", None);
        let parsed = parse_userauth(&plain).expect("plain publickey");
        assert_eq!(parsed.session_id, b"SESSION");
        assert_eq!(parsed.user, b"git");
        assert_eq!(parsed.key_blob, b"KEYBLOB");
        assert_eq!(parsed.host_key, None);

        let bound = userauth(
            b"publickey-hostbound-v00@openssh.com",
            b"SESSION",
            Some(b"HOSTKEY"),
        );
        assert_eq!(
            parse_userauth(&bound).expect("hostbound").host_key,
            Some(&b"HOSTKEY"[..])
        );

        // Other data is never signed: a git commit signature, another method, trailing bytes,
        // an empty session identifier.
        assert!(parse_userauth(b"SSHSIG\0\0\0\x03git").is_none());
        assert!(parse_userauth(&userauth(b"hostbased", b"SESSION", None)).is_none());
        let mut trailing = plain.clone();
        trailing.push(0);
        assert!(parse_userauth(&trailing).is_none());
        assert!(parse_userauth(&userauth(b"publickey", b"", None)).is_none());
        assert!(parse_userauth(&plain[..plain.len() - 3]).is_none());
    }

    #[test]
    fn fingerprints_use_the_openssh_form() {
        // SHA-256 of the empty string, base64 without padding.
        assert_eq!(
            ssh_fingerprint(b""),
            "SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU"
        );
    }

    #[test]
    fn identity_answers_parse_and_reject_short_input() {
        let mut answer = vec![SSH_AGENT_IDENTITIES_ANSWER];
        answer.extend_from_slice(&2u32.to_be_bytes());
        for (blob, comment) in [(&b"K1"[..], &b"one"[..]), (b"K2", b"two")] {
            put_string(&mut answer, blob);
            put_string(&mut answer, comment);
        }
        let identities = parse_identities(&answer).expect("two identities");
        assert_eq!(identities.len(), 2);
        assert_eq!(identities[1].comment, b"two");
        assert!(parse_identities(&answer[..answer.len() - 1]).is_none());
        assert!(parse_identities(&[SSH_AGENT_FAILURE]).is_none());
    }
}
