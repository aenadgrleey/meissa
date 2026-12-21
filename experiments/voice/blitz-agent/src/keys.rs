use anyhow::{Context, Result, ensure};
use security_framework::passwords::{get_generic_password, set_generic_password};
use std::io::{self, IsTerminal, Read};

const SERVICE: &str = "blitz-agent.gemini-live";
const ACCOUNT: &str = "GEMINI_API_KEY";

fn prompt() -> Result<String> {
    Ok(rpassword::prompt_password("Gemini API key (ввод скрыт): ")?)
}

pub fn load() -> Result<String> {
    let raw = match std::env::var(ACCOUNT).or_else(|_| std::env::var("GOOGLE_API_KEY")) {
        Ok(key) => key,
        Err(_) => match get_generic_password(SERVICE, ACCOUNT) {
            Ok(bytes) => {
                String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("invalid key encoding"))?
            }
            Err(e) if e.code() == -25300 => prompt()?,
            Err(e) => return Err(e).context("cannot read Blitz key from macOS Keychain"),
        },
    };
    ensure!(!raw.trim().is_empty(), "empty Gemini key");
    Ok(raw.trim().to_owned())
}

pub fn save() -> Result<()> {
    let raw = if io::stdin().is_terminal() {
        prompt()?
    } else {
        let mut input = String::new();
        io::stdin().take(4097).read_to_string(&mut input)?;
        input
    };
    let key = raw.trim();
    ensure!(
        !key.is_empty() && key.len() <= 4096 && key.bytes().all(|b| b.is_ascii_graphic()),
        "invalid key"
    );
    set_generic_password(SERVICE, ACCOUNT, key.as_bytes())
        .context("cannot save key to macOS Keychain")?;
    ensure!(
        get_generic_password(SERVICE, ACCOUNT)? == key.as_bytes(),
        "Keychain verification failed"
    );
    println!("Keychain entry saved and verified: {SERVICE}");
    Ok(())
}
