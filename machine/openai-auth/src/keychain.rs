//! Platform storage only. OAuth and local development transport live outside this module.
use anyhow::{Result, ensure};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde_json::Value;
const SERVICE: &str = "meissa.openai.codex";
pub(super) fn read(key: &str) -> Result<Option<Value>> {
    read_from(SERVICE, key)
}
pub(super) fn read_from(service: &str, key: &str) -> Result<Option<Value>> {
    match get_generic_password(service, key) {
        Ok(v) => Ok(Some(serde_json::from_slice(&v)?)),
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn save(key: &str, v: &Value) -> Result<()> {
    save_to(SERVICE, key, v)
}
pub(super) fn save_to(service: &str, key: &str, v: &Value) -> Result<()> {
    set_generic_password(service, key, &serde_json::to_vec(v)?)?;
    ensure!(
        read_from(service, key)?.as_ref() == Some(v),
        "Keychain verification failed"
    );
    Ok(())
}
pub(super) fn delete(key: &str) -> Result<()> {
    match delete_generic_password(SERVICE, key) {
        Ok(()) => (),
        Err(e) if e.code() == -25300 => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
