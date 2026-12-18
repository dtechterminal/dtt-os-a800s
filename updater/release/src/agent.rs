//! Signing through an SSH agent (`SSH_AUTH_SOCK`), so the release key can stay on
//! hardware. For an `ssh-ed25519` key the agent returns a plain Ed25519
//! signature over exactly the bytes it was given (RFC 8709 §6), which is what
//! the camera verifies.
//!
//! Hardware that works this way: an Ed25519 key on a YubiKey (or Nitrokey)
//! OpenPGP applet, used through gpg-agent's SSH agent (`enable-ssh-support`).
//!
//! FIDO keys (`sk-ssh-ed25519@openssh.com`) do **not** work and are refused:
//! the authenticator signs `SHA-256(application) || flags || counter ||
//! SHA-256(message)`, not the message, so the result is not an Ed25519
//! signature of our message (updater/README.md "Signing key options").
//!
//! Protocol (draft-ietf-sshm-ssh-agent): every message is `uint32 length, byte
//! type, payload`; strings are `uint32 length, bytes`.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

const REQUEST_IDENTITIES: u8 = 11;
const IDENTITIES_ANSWER: u8 = 12;
const SIGN_REQUEST: u8 = 13;
const SIGN_RESPONSE: u8 = 14;
const FAILURE: u8 = 5;
const ED25519: &[u8] = b"ssh-ed25519";
const SK_ED25519: &[u8] = b"sk-ssh-ed25519@openssh.com";

fn put_string(v: &mut Vec<u8>, s: &[u8]) {
    v.extend_from_slice(&(s.len() as u32).to_be_bytes());
    v.extend_from_slice(s);
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn u32(&mut self) -> Result<u32, String> {
        if self.0.len() < 4 {
            return Err("agent reply truncated".into());
        }
        let (a, b) = self.0.split_at(4);
        self.0 = b;
        Ok(u32::from_be_bytes([a[0], a[1], a[2], a[3]]))
    }
    fn string(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        if self.0.len() < n {
            return Err("agent reply truncated".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
}

/// The SSH wire encoding of an Ed25519 public key.
pub fn key_blob(public_key: &[u8; 32]) -> Vec<u8> {
    let mut v = Vec::new();
    put_string(&mut v, ED25519);
    put_string(&mut v, public_key);
    v
}

fn call(sock: &mut UnixStream, msg_type: u8, payload: &[u8]) -> Result<(u8, Vec<u8>), String> {
    let mut m = Vec::with_capacity(payload.len() + 5);
    m.extend_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
    m.push(msg_type);
    m.extend_from_slice(payload);
    sock.write_all(&m).map_err(|e| e.to_string())?;
    let mut len = [0u8; 4];
    sock.read_exact(&mut len).map_err(|e| e.to_string())?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > 256 * 1024 {
        return Err("bad agent reply length".into());
    }
    let mut body = vec![0u8; len];
    sock.read_exact(&mut body).map_err(|e| e.to_string())?;
    Ok((body[0], body[1..].to_vec()))
}

/// Signs `message` with the agent key whose public key is `public_key`.
pub fn sign(socket: &Path, public_key: &[u8; 32], message: &[u8]) -> Result<[u8; 64], String> {
    let mut s =
        UnixStream::connect(socket).map_err(|e| format!("SSH agent {}: {e}", socket.display()))?;
    let (t, body) = call(&mut s, REQUEST_IDENTITIES, &[])?;
    if t != IDENTITIES_ANSWER {
        return Err(format!(
            "agent: unexpected reply {t} to the identity request"
        ));
    }
    let want = key_blob(public_key);
    let mut c = Cursor(&body);
    let n = c.u32()?;
    let mut found = false;
    let mut saw_sk = false;
    for _ in 0..n {
        let blob = c.string()?;
        let _comment = c.string()?;
        if blob == want.as_slice() {
            found = true;
        }
        let mut bc = Cursor(blob);
        if bc.string().map(|t| t == SK_ED25519).unwrap_or(false) {
            saw_sk = true;
        }
    }
    if !found {
        return Err(if saw_sk {
            "the agent holds only a FIDO sk-ssh-ed25519 key for this; FIDO signatures are not plain Ed25519 \
             signatures of the message and the camera cannot verify them (README \"Signing key options\")"
                .into()
        } else {
            "the release key is not in the SSH agent (check `ssh-add -L` and the public key)".into()
        });
    }
    let mut req = Vec::new();
    put_string(&mut req, &want);
    put_string(&mut req, message);
    req.extend_from_slice(&0u32.to_be_bytes()); // flags: none
    let (t, body) = call(&mut s, SIGN_REQUEST, &req)?;
    if t == FAILURE {
        return Err("agent refused to sign (touch or PIN needed?)".into());
    }
    if t != SIGN_RESPONSE {
        return Err(format!("agent: unexpected reply {t} to the sign request"));
    }
    let mut c = Cursor(&body);
    let sig_blob = c.string()?;
    let mut sc = Cursor(sig_blob);
    if sc.string()? != ED25519 {
        return Err("agent returned a non-Ed25519 signature".into());
    }
    let sig = sc.string()?;
    sig.try_into()
        .map_err(|_| "agent signature is not 64 bytes".to_string())
}
