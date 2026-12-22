//! A fixed, separately installed Keychain client for opt-in macOS development builds.
use super::{Action, Credentials, keychain_access, oauth_client, profile_key};
use anyhow::{Context, Result, ensure};
use core_foundation::{base::TCFType, data::CFData, url::CFURL};
use security_framework::os::macos::code_signing::{
    Flags, GuestAttributes, SecCode, SecRequirement, SecStaticCode,
};
use std::{
    io::{Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Command, Stdio},
};

fn requirement(id: &str) -> Result<SecRequirement> {
    let cert = option_env!("MEISSA_SIGNING_IDENTITY").context("Local signing disabled")?;
    ensure!(
        cert.len() == 40 && cert.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid signer"
    );
    Ok(format!(r#"identifier "{id}" and certificate leaf = H"{cert}""#).parse()?)
}

pub(super) fn request(path: &str, key: &str, action: Action) -> Result<Option<Credentials>> {
    let url = CFURL::from_path(Path::new(path), false).context("Invalid helper path")?;
    SecStaticCode::from_path(&url, Flags::NONE)?.check_validity(
        Flags::STRICT_VALIDATE,
        &requirement("dev.meissa.local.auth")?,
    )?;
    let (mut client, child_socket) = UnixStream::pair()?;
    let mut child = Command::new(path)
        .env_clear()
        .stdin(Stdio::from(OwnedFd::from(child_socket)))
        .stdout(Stdio::null())
        .spawn()?;
    let response = (|| -> Result<_> {
        // An old helper rejects JSON before reading Keychain or starting OAuth.
        client.write_all(&serde_json::to_vec(&("codex", key, action))?)?;
        client.shutdown(Shutdown::Write)?;
        let mut bytes = Vec::new();
        client.take(65537).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 65536, "Invalid auth reply");
        Ok(bytes)
    })();
    ensure!(child.wait()?.success(), "Local authentication failed");
    Ok(serde_json::from_slice(&response?)?)
}

// LOCAL_PEERTOKEN identifies the process that created the socket pair. A caller
// cannot authenticate by sending a PID or by choosing the executable's name.
fn verify_peer(socket: &UnixStream, expected: &SecRequirement) -> Result<()> {
    let mut token = [0u8; 32];
    let mut size = token.len() as libc::socklen_t;
    // SAFETY: the fd remains live and size bounds writes to the audit_token_t buffer.
    let status = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure!(size as usize == token.len(), "Invalid peer audit token");
    let audit = CFData::from_buffer(&token);
    let mut guest = GuestAttributes::new();
    guest.set_audit_token(audit.as_concrete_TypeRef());
    let peer = SecCode::copy_guest_with_attribues(None, &guest, Flags::NONE)?;
    peer.check_validity(Flags::NONE, expected)?;
    Ok(())
}

pub fn serve_local_auth() -> Result<()> {
    let mut socket = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    verify_peer(&socket, &requirement("dev.meissa.local")?)?;
    let mut request = Vec::new();
    (&socket).take(129).read_to_end(&mut request)?;
    ensure!(request.len() <= 128, "Invalid auth request");
    let (protocol, key, action): (String, String, Action) = serde_json::from_slice(&request)?;
    ensure!(protocol == "codex", "Unsupported authentication protocol");
    if key != "account" {
        profile_key(key.strip_prefix("account:").context("Invalid account")?)?;
    }
    let reply = keychain_access(&oauth_client()?, &key, action)?;
    socket.write_all(&serde_json::to_vec(&reply)?)?;
    Ok(())
}

#[test]
fn rejects_unrelated_socket_creator() -> Result<()> {
    let (_, socket) = UnixStream::pair()?;
    let wrong = r#"identifier "dev.meissa.unrelated""#.parse()?;
    assert!(verify_peer(&socket, &wrong).is_err());
    Ok(())
}
